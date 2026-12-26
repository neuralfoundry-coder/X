//! 통합 테스트용: 모든 화면을 기록하는 셸과 에이전트 시작.
#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value, json};
use x_agent_core::{Agent, AgentOptions};
use x_config::Dirs;
use x_core::{CommandError, Origin, Outcome};
use x_pal_fake::Fake;
use x_viewmodel::*;

#[derive(Default)]
pub struct Recorder {
    pub huds: Mutex<Vec<HudVm>>,
    pub palettes: Mutex<Vec<PaletteVm>>,
    pub panels: Mutex<Vec<PanelVm>>,
    pub settings: Mutex<Vec<SettingsVm>>,
    pub status: Mutex<Vec<StatusItemsVm>>,
    pub requests: Mutex<Vec<ShellRequest>>,
    pub views: Mutex<Vec<(String, Value)>>,
}

impl ShellSink for Recorder {
    fn palette(&self, vm: PaletteVm) {
        self.palettes.lock().push(vm);
    }
    fn hud(&self, vm: HudVm) {
        self.huds.lock().push(vm)
    }
    fn status_items(&self, vm: StatusItemsVm) {
        self.status.lock().push(vm)
    }
    fn panel(&self, vm: PanelVm) {
        self.panels.lock().push(vm)
    }
    fn settings(&self, vm: SettingsVm) {
        self.settings.lock().push(vm)
    }
    fn safe_mode(&self, _: SafeModeVm) {}
    fn request(&self, r: ShellRequest) {
        self.requests.lock().push(r)
    }
    fn view(&self, kind: &str, vm: Value) {
        self.views.lock().push((kind.into(), vm))
    }
}

impl Recorder {
    /// 이 종류의 마지막 화면.
    pub fn view_of<T: serde::de::DeserializeOwned>(&self, kind: &str) -> Option<T> {
        let v = self.views.lock().iter().rev().find(|(k, _)| k == kind).map(|(_, v)| v.clone())?;
        Some(serde_json::from_value(v).expect("뷰 모델"))
    }
    pub fn sheet(&self) -> SheetVm {
        self.view_of(VIEW_SHEET).expect("시트")
    }
    pub fn hud(&self) -> HudVm {
        self.huds.lock().last().cloned().expect("HUD")
    }
    pub fn panel_vm(&self) -> PanelVm {
        self.panels.lock().last().cloned().expect("패널")
    }
}

pub struct Rig {
    pub a: Arc<Agent>,
    pub rec: Arc<Recorder>,
    pub fake: Fake,
    pub dirs: Dirs,
}

pub fn dirs(name: &str) -> Dirs {
    let p = std::env::temp_dir().join(format!("x-cmd-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    let d = Dirs::with_root(p);
    d.ensure().unwrap();
    d
}

pub async fn start(fake: Fake, dirs: Dirs) -> Rig {
    start_with(fake, dirs, |_| {}).await
}

pub async fn start_with(fake: Fake, dirs: Dirs, f: impl FnOnce(&mut AgentOptions)) -> Rig {
    boot(fake, dirs, f, |_| {}).await
}

/// 부팅하기 전에 `before`를 부른다. 시험용 공개 키를 미리 심을 때 쓴다.
pub async fn start_trusting(fake: Fake, dirs: Dirs, before: impl FnOnce(&Agent)) -> Rig {
    boot(fake, dirs, |_| {}, before).await
}

async fn boot(fake: Fake, dirs: Dirs, f: impl FnOnce(&mut AgentOptions), before: impl FnOnce(&Agent)) -> Rig {
    let rec = Arc::new(Recorder::default());
    let mut o = AgentOptions {
        paid_tiers: true,
        require_terms: false,
        platform: fake.platform(),
        permissions: None,
        shell: rec.clone(),
        system_lang: "ko".into(),
        dirs: Some(dirs.clone()),
        control_api: false,
        watchdog: false,
        log_level: None,
    };
    f(&mut o);
    let a = Agent::start_in_with(o, before).await.unwrap();
    Rig { a, rec, fake, dirs }
}

/// 보낸 일이 끝날 만큼 기다린다. 느린 기기(CI)에서는 `X_TEST_SLOW`배로 기다린다.
pub async fn settle() {
    let slow = std::env::var("X_TEST_SLOW").ok().and_then(|v| v.parse().ok()).unwrap_or(1u32);
    tokio::time::sleep(Duration::from_millis(300) * slow).await;
}

impl Rig {
    pub async fn run(&self, id: &str, args: Value, o: Origin) -> Result<Outcome, CommandError> {
        self.a.invoke_async(id, args, o, false).await
    }
    /// 화면의 의도를 보내고 처리되기를 기다린다.
    pub async fn intent(&self, v: Value) {
        self.a.settings_intent(v);
        settle().await;
    }
    pub async fn button(&self, sheet: &str, b: &str) {
        self.intent(json!({ "view": "sheet_button", "id": sheet, "button": b })).await;
    }
    /// 시트의 줄 값을 바꾼다. 값은 TOML 리터럴.
    pub async fn sheet_set(&self, sheet: &str, key: &str, v: &str) {
        self.intent(json!({ "view": "sheet_value", "id": sheet, "key": key, "toml_value": v })).await;
    }
    pub async fn set(&self, key: &str, v: &str) {
        self.intent(json!({ "intent": "set_value", "key": key, "toml_value": v })).await;
    }
    pub fn settings_vm(&self) -> SettingsVm {
        self.rec.settings.lock().last().cloned().expect("설정 창")
    }
    /// 설정 창에서 이 경로를 열고 그 화면을 준다.
    pub async fn page(&self, path: &str) -> SettingsPageVm {
        self.intent(json!({ "intent": "navigate", "page": path })).await;
        self.settings_vm().page
    }
    pub fn config_text(&self, file: &str) -> String {
        std::fs::read_to_string(self.dirs.config.join(file)).unwrap_or_default()
    }
}

pub fn rows(sections: &[SettingSectionVm]) -> Vec<&SettingRowVm> {
    sections.iter().flat_map(|s| &s.rows).collect()
}

pub fn row<'a>(sections: &'a [SettingSectionVm], key: &str) -> &'a SettingRowVm {
    rows(sections)
        .into_iter()
        .find(|r| r.key == key)
        .unwrap_or_else(|| panic!("{key}: {:?}", rows(sections).iter().map(|r| &r.key).collect::<Vec<_>>()))
}

pub fn app(id: &str, name: &str, running: bool) -> x_pal::AppEntry {
    x_pal::AppEntry {
        id: id.into(),
        name: name.into(),
        localized_names: vec![],
        path: format!("/Applications/{name}.app"),
        running,
    }
}

/// 상태를 바꿀 수 있는 권한 조회.
#[derive(Default)]
pub struct Perms(
    pub Mutex<std::collections::HashMap<x_pal::Permission, x_pal::PermissionState>>,
    pub Mutex<Vec<String>>,
);

impl x_pal::Permissions for Perms {
    fn status(&self, p: x_pal::Permission) -> x_pal::PermissionState {
        self.0.lock().get(&p).copied().unwrap_or(x_pal::PermissionState::NotDetermined)
    }
    fn request(&self, p: x_pal::Permission) {
        self.1.lock().push(p.id().into());
    }
    fn open_settings(&self, p: x_pal::Permission) {
        self.1.lock().push(format!("open:{}", p.id()));
    }
}
